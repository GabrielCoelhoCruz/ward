//! T3 Code feed (T3 Code v0.1.14): the server's shell stream, `orchestration.subscribeShell` on
//! its WebSocket (Effect RPC, one JSON frame per message), turned into rows; and the commands
//! that answer a thread's runtime request or send it a message.
//!
//! The stream sends one snapshot of every project and thread (9.5 MB on a Mac with 3,000
//! threads), then a `thread.updated` item each time a thread changes. The server sends the next
//! chunk only after the client acks the last one. Only threads that need the user, work, or
//! finished in the last [`DONE_TTL_MS`] become rows.

use std::collections::BTreeMap;

use serde::de::{DeserializeOwned, IgnoredAny};
use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};

use crate::opencode::Refused;
use crate::{Answer, Ask, AskKind, Base, Board, Choice, DONE_TTL_MS, Delivery, Jump, Key, Millis, Outgoing, PromptTo, Reply, Route, Session, Shape, Tool};

// ---------------------------------------------------------------- what the server sends

/// One message from the server.
#[derive(Debug, PartialEq)]
pub enum Frame {
    /// Items of the stream that request `request` opened. Ack each chunk, or no more come.
    Chunk { request: String, items: Vec<Item> },
    /// The end of request `request`: its value, or why it failed.
    Exit { request: String, result: Result<Value, Failure> },
    /// The server's keepalive (every 20 s, measured).
    Pong,
    Ping,
    /// A frame the rail does not read.
    Other,
}

/// One item of the shell stream.
#[derive(Debug, PartialEq)]
pub enum Item {
    /// Every project and thread as of `sequence`. A snapshot that names the folders whose
    /// repository it resolved (`resolvedRepositoryIdentityRoots`) only refreshes those projects:
    /// its empty thread list says nothing about threads.
    Snapshot { sequence: u64, projects: Vec<Project>, threads: Vec<Thread>, authoritative: bool },
    Thread { sequence: u64, thread: Box<Thread> },
    /// A `thread.updated` whose thread the rail could not read: skipped, but a reconnect still
    /// resumes after it.
    Unreadable { sequence: u64 },
    /// Deleted or archived.
    ThreadRemoved { sequence: u64, thread: String },
    Project(Project),
    ProjectRemoved(String),
    Other,
}

/// The part of a thread's shell the rail reads.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Thread {
    pub id: String,
    pub project_id: String,
    #[serde(default)]
    pub title: String,
    pub status: String,
    #[serde(default)]
    pub pending_runtime_request: Option<Pending>,
    #[serde(default)]
    pub lineage: Option<Lineage>,
    #[serde(default)]
    pub worktree_path: Option<String>,
    #[serde(default)]
    pub latest_run_started_at: Option<String>,
    #[serde(default)]
    pub latest_run_completed_at: Option<String>,
    #[serde(default)]
    pub last_error: Option<String>,
    #[serde(default)]
    pub updated_at: Option<String>,
    #[serde(default)]
    pub archived_at: Option<String>,
    #[serde(default)]
    pub deleted_at: Option<String>,
    #[serde(default)]
    pub active_run_id: Option<String>,
}

/// The runtime request a thread waits on.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Pending {
    pub id: String,
    pub kind: String,
    #[serde(default)]
    pub created_at: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Lineage {
    #[serde(default)]
    pub relationship_to_parent: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Project {
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub workspace_root: String,
}

/// Why a request failed, as the rail acts on it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    /// The runtime request is no longer pending: someone answered it, here or in T3 Code.
    AlreadyAnswered,
    /// The thread does not exist (deleted).
    NoThread,
    Other(String),
}

/// A value that is `None` when it is not the shape the rail expects, so one odd thread or project
/// does not fail its whole message. Only that one value is held as a `Value` while it parses.
struct Lenient<T>(Option<T>);

impl<T> Default for Lenient<T> {
    fn default() -> Self {
        Lenient(None)
    }
}

impl<'de, T: DeserializeOwned> Deserialize<'de> for Lenient<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(Lenient(serde_json::from_value(Value::deserialize(d)?).ok()))
    }
}

// The wire shapes. Fields the rail does not name are skipped, not copied, so the first frame
// costs about its own size in memory.
#[derive(Deserialize)]
struct RawFrame {
    #[serde(rename = "_tag")]
    tag: String,
    #[serde(rename = "requestId", default)]
    request_id: Option<String>,
    #[serde(default)]
    values: Option<Vec<RawItem>>,
    #[serde(default)]
    exit: Option<RawExit>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawItem {
    kind: String,
    #[serde(default)]
    sequence: Option<u64>,
    #[serde(default)]
    snapshot: Option<RawSnapshot>,
    #[serde(default)]
    thread: Lenient<Thread>,
    #[serde(default)]
    thread_id: Option<String>,
    #[serde(default)]
    project: Lenient<Project>,
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    resolved_repository_identity_roots: Option<IgnoredAny>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawSnapshot {
    snapshot_sequence: u64,
    #[serde(default)]
    projects: Vec<Lenient<Project>>,
    #[serde(default)]
    threads: Vec<Lenient<Thread>>,
}

#[derive(Deserialize)]
struct RawExit {
    #[serde(rename = "_tag")]
    tag: String,
    #[serde(default)]
    value: Option<Value>,
    #[serde(default)]
    cause: Option<Value>,
}

/// The frames of one WebSocket message (one JSON object per line).
pub fn parse_message(text: &str) -> Result<Vec<Frame>, String> {
    text.lines().filter(|l| !l.trim().is_empty()).map(parse_frame).collect()
}

fn parse_frame(line: &str) -> Result<Frame, String> {
    let raw: RawFrame = serde_json::from_str(line).map_err(|e| format!("T3 Code sent a frame the rail cannot read: {e}"))?;
    let request = raw.request_id.unwrap_or_default();
    Ok(match raw.tag.as_str() {
        "Chunk" => Frame::Chunk { request, items: raw.values.unwrap_or_default().into_iter().map(item).collect() },
        "Exit" => {
            let exit = raw.exit.ok_or("T3 Code sent an Exit with no exit")?;
            let result = match exit.tag.as_str() {
                "Success" => Ok(exit.value.unwrap_or(Value::Null)),
                _ => Err(failure(exit.cause.as_ref())),
            };
            Frame::Exit { request, result }
        }
        "Pong" => Frame::Pong,
        "Ping" => Frame::Ping,
        _ => Frame::Other,
    })
}

fn item(raw: RawItem) -> Item {
    let sequence = raw.sequence.unwrap_or(0);
    match (raw.kind.as_str(), raw.snapshot, raw.thread.0, raw.thread_id, raw.project.0, raw.project_id) {
        ("snapshot", Some(s), ..) => Item::Snapshot {
            sequence: s.snapshot_sequence,
            projects: s.projects.into_iter().filter_map(|p| p.0).collect(),
            // A thread the rail cannot read gets no row; T3 Code still shows it.
            threads: s.threads.into_iter().filter_map(|t| t.0).collect(),
            authoritative: raw.resolved_repository_identity_roots.is_none(),
        },
        ("thread.updated", _, Some(thread), ..) => Item::Thread { sequence, thread: Box::new(thread) },
        ("thread.updated", ..) => Item::Unreadable { sequence },
        ("thread.removed", _, _, Some(thread), ..) => Item::ThreadRemoved { sequence, thread },
        ("project.updated", _, _, _, Some(project), _) => Item::Project(project),
        ("project.removed", .., Some(project)) => Item::ProjectRemoved(project),
        _ => Item::Other,
    }
}

/// What a failed request says: the error's message, read as the rail acts on it.
fn failure(cause: Option<&Value>) -> Failure {
    let first = cause.and_then(|c| c.get(0));
    let message = first
        .and_then(|c| c.pointer("/error/message").or_else(|| c.pointer("/error/detail")).or_else(|| c.get("defect")))
        .map(|m| m.as_str().map_or_else(|| m.to_string(), str::to_owned))
        .unwrap_or_else(|| "T3 Code refused the request".into());
    if message.ends_with(" is resolved.") || message.contains("is not pending") || message.contains("No pending") {
        Failure::AlreadyAnswered
    } else if message.contains("No orchestration projection exists for thread") {
        Failure::NoThread
    } else {
        Failure::Other(message)
    }
}

// ---------------------------------------------------------------- what the rail sends

/// The stream subscription's request id; detail requests count up from 2.
pub const STREAM: &str = "1";

/// A request frame.
pub fn request(id: &str, tag: &str, payload: Value) -> String {
    json!({ "_tag": "Request", "id": id, "tag": tag, "payload": payload, "headers": [] }).to_string()
}

/// The ack that lets the server send the stream's next chunk.
pub fn ack(id: &str) -> String {
    json!({ "_tag": "Ack", "requestId": id }).to_string()
}

/// The shell subscription. `after`: the last sequence the board has, so a reconnect gets only
/// what changed since, not the whole snapshot again.
pub fn subscribe(after: Option<u64>) -> String {
    let payload = match after {
        Some(sequence) => json!({ "afterSequence": sequence }),
        None => json!({}),
    };
    request(STREAM, "orchestration.subscribeShell", payload)
}

/// The request that reads runtime request `request`'s card: its command or its questions.
pub fn detail_request(id: &str, thread: &str, request_id: &str) -> String {
    request(id, "orchestration.getTurnItem", json!({ "threadId": thread, "itemId": format!("turn-item:runtime-request:{}", encode(request_id)) }))
}

/// `encodeURIComponent`: everything but letters, digits and `-_.!~*'()` percent-encoded.
fn encode(text: &str) -> String {
    text.bytes()
        .map(|b| if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") })
        .collect()
}

/// The desktop app's link to a thread (`t3code://threads/<environment>/<thread>`), which it
/// opens at that thread. `environment` is the server's `userdata/environment-id`.
pub fn link(environment: &str, thread: &str) -> String {
    format!("t3code://threads/{}/{}", encode(environment.trim()), encode(thread))
}

/// The `orchestration.dispatchCommand` payload that sends `out`, with `id` as its command id
/// (and message id). An answer to a permission never sends `acceptAlways`: Claude Code reads it
/// as a deny (T3 Code v0.1.14), so the rail offers no "always" for T3 Code.
pub fn command(out: &Outgoing, id: &str) -> Result<Value, Refused> {
    let text = |t: &str| Some(t.trim().to_owned()).filter(|t| !t.is_empty());
    match out {
        Outgoing::Prompt { to: PromptTo::T3 { thread }, text: t, delivery } => {
            (!thread.is_empty()).then_some(()).ok_or(Refused::BadId)?;
            let t = text(t).ok_or(Refused::Empty)?;
            let mut body = json!({
                "type": "message.dispatch", "commandId": id, "threadId": thread, "messageId": id, "text": t, "attachments": [],
            });
            match delivery {
                // As `t3 thread send` does: a busy thread takes it as its next turn.
                Delivery::Queue => {
                    body["dispatchMode"] = json!({ "type": "queue_after_active" });
                    body["explicitQueue"] = json!(true);
                }
                // Into the run the user chose to steer; T3 Code refuses it once that run ended.
                Delivery::Steer { run } => {
                    (!run.is_empty()).then_some(()).ok_or(Refused::BadId)?;
                    body["dispatchMode"] = json!({ "type": "steer_active", "targetRunId": run });
                }
            }
            body["createdBy"] = json!("user");
            body["creationSource"] = json!("web");
            Ok(body)
        }
        Outgoing::Answer { to: Reply { route: Route::T3 { thread, request }, shape }, answer } => {
            (!thread.is_empty() && !request.is_empty()).then_some(()).ok_or(Refused::BadId)?;
            let mut body = json!({ "type": "runtime-request.respond", "commandId": id, "threadId": thread, "requestId": request });
            match (shape, answer) {
                (Shape::Permission { .. }, Answer::Allow) => body["decision"] = json!("accept"),
                (Shape::Permission { .. }, Answer::Deny { reason }) => {
                    body["decision"] = json!("decline");
                    if let Some(reason) = reason.as_deref().and_then(text) {
                        body["feedback"] = json!(reason);
                    }
                }
                (Shape::Question { field, choices, custom, .. }, Answer::Choose(v) | Answer::Text(v)) => {
                    let value = text(v).ok_or(Refused::Empty)?;
                    if !custom && !choices.is_empty() && !choices.iter().any(|c| c.value == value) {
                        return Err(Refused::NotAChoice);
                    }
                    body["answers"] = json!({ field.as_str(): value });
                }
                _ => return Err(Refused::DoesNotFit),
            }
            Ok(body)
        }
        Outgoing::Prompt { .. } | Outgoing::Answer { .. } => Err(Refused::OtherTool),
    }
}

// ---------------------------------------------------------------- onto the board

/// Project folders by id, for the rows' subtitles.
pub type Projects = BTreeMap<String, String>;

/// The newest sequence in `items`: where a reconnect resumes.
pub fn last_sequence(items: &[Item]) -> Option<u64> {
    items
        .iter()
        .filter_map(|i| match i {
            Item::Snapshot { sequence, authoritative: true, .. } | Item::Thread { sequence, .. } | Item::Unreadable { sequence } | Item::ThreadRemoved { sequence, .. } => Some(*sequence),
            _ => None,
        })
        .max()
}

/// The runtime requests in `items` that a row will show, by thread: the feed reads each one's
/// card once.
pub fn pending_requests(items: &[Item]) -> Vec<(String, String)> {
    let threads = items.iter().flat_map(|i| match i {
        Item::Snapshot { threads, .. } => threads.iter().collect::<Vec<_>>(),
        Item::Thread { thread, .. } => vec![thread.as_ref()],
        _ => vec![],
    });
    threads
        .filter(|t| t.archived_at.is_none() && t.deleted_at.is_none())
        .filter_map(|t| Some((t.id.clone(), t.pending_runtime_request.as_ref()?.id.clone())))
        .collect()
}

/// Applies stream items. Items from an authoritative snapshot set the whole T3 Code board, so a
/// row whose thread left it goes; `thread.updated` items are live.
pub fn apply(board: &mut Board, items: Vec<Item>, now: Millis) {
    for item in items {
        match item {
            Item::Snapshot { projects, threads, authoritative: true, .. } => {
                board.t3 = projects.into_iter().map(|p| (p.id, p.workspace_root)).collect();
                let mut keep = std::collections::BTreeSet::new();
                for t in threads {
                    if let Some(id) = upsert(board, t, false, now) {
                        keep.insert(id);
                    }
                }
                for key in board.keys(Tool::T3) {
                    if !keep.contains(&key.id) {
                        board.remove(&key);
                    }
                }
            }
            Item::Snapshot { projects, .. } => board.t3.extend(projects.into_iter().map(|p| (p.id, p.workspace_root))),
            Item::Thread { thread, .. } => {
                let id = thread.id.clone();
                if upsert(board, *thread, true, now).is_none() {
                    board.remove(&Key::new(Tool::T3, id));
                }
            }
            Item::ThreadRemoved { thread, .. } => board.remove(&Key::new(Tool::T3, thread)),
            Item::Project(p) => {
                board.t3.insert(p.id, p.workspace_root);
            }
            Item::ProjectRemoved(id) => {
                board.t3.remove(&id);
            }
            Item::Unreadable { .. } | Item::Other => {}
        }
    }
}

/// A thread's row state, or `None` when it gets no row: idle, stopped, archived, finished
/// before the recency window, or a subagent (its parent's row stands for it) with nothing to ask.
fn row_state(t: &Thread, now: Millis) -> Option<(Base, Millis)> {
    if t.archived_at.is_some() || t.deleted_at.is_some() {
        return None;
    }
    let at = |v: &Option<String>| v.as_deref().and_then(crate::rex::parse_time);
    let started = at(&t.latest_run_started_at).or(at(&t.updated_at)).unwrap_or(now);
    let finished = at(&t.latest_run_completed_at).or(at(&t.updated_at)).unwrap_or(now);
    let recent = now.saturating_sub(finished) < DONE_TTL_MS;
    let base = match t.status.as_str() {
        "preparing" | "queued" | "starting" | "running" | "waiting" => Some((Base::Running, started)),
        "completed" if recent => Some((Base::Done, finished)),
        "failed" if recent => Some((Base::Error, finished)),
        _ => None,
    };
    let subagent = t.lineage.as_ref().and_then(|l| l.relationship_to_parent.as_deref()) == Some("subagent");
    match (&t.pending_runtime_request, base) {
        (Some(_), base) => Some(base.unwrap_or((Base::Running, started))),
        (None, _) if subagent => None,
        (None, base) => base,
    }
}

/// What a runtime request kind asks for, and its one-word name until its card is read.
fn ask_kind(kind: &str) -> (AskKind, String) {
    let ask = match kind {
        "user_input" | "mcp-elicitation" | "auth_refresh" | "dynamic_tool_call" => AskKind::Input,
        _ => AskKind::Approval,
    };
    let name = match kind {
        "user_input" => "question".to_owned(),
        other => other.replace(['-', '_'], " "),
    };
    (ask, name)
}

/// Puts thread `t` on the board. `None` when it gets no row (and the caller removes any).
fn upsert(board: &mut Board, t: Thread, live: bool, now: Millis) -> Option<String> {
    let (base, since) = row_state(&t, now)?;
    let dir = t.worktree_path.clone().or_else(|| board.t3.get(&t.project_id).cloned()).unwrap_or_default();
    let key = Key::new(Tool::T3, t.id.clone());
    let read = t.pending_runtime_request.as_ref().and_then(|p| board.t3_cards.iter().find(|(r, _)| *r == p.id)).map(|(_, card)| card.clone());
    let s = board.entry(key.clone(), |k| Session::new(k.clone(), "", "", base, since, Jump::None))?;
    s.title = Some(t.title.trim()).filter(|t| !t.is_empty()).unwrap_or("T3 Code thread").to_owned();
    s.dir = dir;
    s.jump = Jump::T3 { thread: t.id.clone() };
    s.prompt = Some(PromptTo::T3 { thread: t.id.clone() });
    s.run = t.active_run_id.clone().filter(|r| !r.is_empty());
    if s.base != base {
        s.set_base(base, since);
    } else if s.since != since {
        // A new run, in the same state: it is news again.
        s.since = since;
        s.dismissed = false;
        s.denied = None;
    }
    s.detail = if base == Base::Error { Some(t.last_error.clone().unwrap_or_else(|| "failed".into())) } else { None };

    let gone: Vec<String> = s.asks.iter().filter(|a| t.pending_runtime_request.as_ref().is_none_or(|p| p.id != a.id)).map(|a| a.id.clone()).collect();
    if let Some(p) = &t.pending_runtime_request
        && !s.asks.iter().any(|a| a.id == p.id)
    {
        let (kind, summary) = ask_kind(&p.kind);
        let since = p.created_at.as_deref().and_then(crate::rex::parse_time).unwrap_or(now);
        let mut ask = Ask { id: p.id.clone(), kind, summary, since, live, reply: None };
        if let Some(card) = &read {
            card.fill(&mut ask);
        }
        s.asks.push(ask);
        s.denied = None;
    }
    for id in gone {
        board.answer_ask(&key, &id, false, now);
    }
    Some(t.id)
}

/// Fills in runtime request `request` of `thread` from its card (`orchestration.getTurnItem`'s
/// value): the command, the question and its options, and the answer the rail can send. A
/// command gets Allow and Deny; a question with one single-pick question gets its options; any
/// other kind only shows.
pub fn apply_detail(board: &mut Board, thread: &str, request: &str, value: &Value) {
    let Some(card) = card(thread, request, value) else { return };
    // Kept by request: the card can come before the ask shows, or the ask can leave and come back,
    // and the feed reads each card only once.
    board.t3_cards.retain(|(r, _)| r != request);
    if board.t3_cards.len() >= CARDS_KEPT {
        board.t3_cards.pop_front();
    }
    board.t3_cards.push_back((request.to_owned(), card.clone()));
    if let Some(ask) = board.get_mut(&Key::new(Tool::T3, thread)).and_then(|s| s.asks.iter_mut().find(|a| a.id == request)) {
        card.fill(ask);
    }
}

/// How many read cards the board keeps for asks that are not on it yet or that come back.
const CARDS_KEPT: usize = 64;

/// What a runtime request's card adds to its ask: the summary when the card has one, and the answer
/// the rail can send.
#[derive(Clone, Debug)]
pub struct Card {
    summary: Option<String>,
    reply: Option<Reply>,
}

impl Card {
    fn fill(&self, ask: &mut Ask) {
        if let Some(summary) = &self.summary {
            ask.summary = summary.clone();
        }
        ask.reply = self.reply.clone();
    }
}

/// Read cards, oldest first, by request id.
pub type Cards = std::collections::VecDeque<(String, Card)>;

/// The card in `value` (`orchestration.getTurnItem`'s value) for request `request` of `thread`.
fn card(thread: &str, request: &str, value: &Value) -> Option<Card> {
    let card = value.get("item").filter(|c| c.is_object())?;
    let route = Route::T3 { thread: thread.to_owned(), request: request.to_owned() };
    let str_of = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
    match card.get("type").and_then(Value::as_str) {
        Some("approval_request") => {
            let kind = str_of(card, "requestKind").unwrap_or_else(|| "permission".into());
            let name = ask_kind(&kind).1;
            // The prompt is the command as it runs: kept whole, so the rail checks every character
            // it draws. T3 Code may send none, and then there is nothing to allow from the rail.
            let prompt = card.get("prompt").and_then(Value::as_str).filter(|p| !p.trim().is_empty());
            let summary = prompt.map(|prompt| format!("{name}: {prompt}"));
            let reply = (kind == "command" && prompt.is_some()).then(|| Reply { route, shape: Shape::Permission { always: vec![] } });
            Some(Card { summary, reply })
        }
        Some("user_input_request") => {
            let questions = card.get("questions").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
            let q = questions.first()?;
            let summary = str_of(q, "question");
            let single = questions.len() == 1 && q.get("multiSelect").and_then(Value::as_bool) != Some(true);
            let Some(field) = str_of(q, "id").filter(|_| single) else { return Some(Card { summary, reply: None }) };
            let choices = q
                .get("options")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or_default()
                .iter()
                .filter_map(|o| str_of(o, "label"))
                .map(|label| Choice { value: label.clone(), label })
                .collect();
            let custom = q.get("allowCustomAnswer").and_then(Value::as_bool).unwrap_or(false);
            let question = summary.clone().unwrap_or_else(|| "question".into());
            Some(Card { summary, reply: Some(Reply { route, shape: Shape::Question { question, field, choices, custom } }) })
        }
        _ => None,
    }
}

// ---------------------------------------------------------------- why a thread asks

/// The request for a thread's projection (`orchestration.getThreadProjection`): its turn items,
/// from which [`context`] reads why a request was made.
pub fn projection_request(id: &str, thread: &str) -> String {
    request(id, "orchestration.getThreadProjection", json!({ "threadId": thread }))
}

/// Why runtime request `request` was made, from the thread's projection (`turnItems`, the
/// thread's own top-level items): the user's prompt that started its turn, what the agent wrote
/// after it and before the request, and a file change's diff when T3 Code sent its text. A
/// request the projection does not hold yet reads the newest turn.
pub fn context(projection: &Value, request: &str) -> Option<crate::context::Context> {
    let mut items: Vec<&Value> = projection.get("turnItems")?.as_array()?.iter().filter(|i| i.get("parentItemId").is_none_or(Value::is_null)).collect();
    items.sort_by_key(|i| i.get("ordinal").and_then(Value::as_u64).unwrap_or(0));
    let end = items.iter().position(|i| i.get("requestId").and_then(Value::as_str) == Some(request)).unwrap_or(items.len());
    let turn = &items[..end];
    let kind = |i: &Value| i.get("type").and_then(Value::as_str).unwrap_or_default().to_owned();
    let text = |i: &Value| i.get("text").and_then(Value::as_str).map(str::trim).filter(|t| !t.is_empty()).map(str::to_owned);
    let start = turn.iter().rposition(|i| kind(i) == "user_message" && text(i).is_some());
    let asked = start.and_then(|s| text(turn[s]));
    let turn = &turn[start.map_or(0, |s| s + 1)..];
    let said = turn.iter().filter(|i| kind(i) == "assistant_message").filter_map(|i| text(i)).collect();
    let change = turn.iter().rev().find(|i| kind(i) == "file_change").and_then(|i| {
        let s = |k: &str| i.get(k).and_then(Value::as_str);
        Some(crate::context::change(s("fileName")?.to_owned(), &[(s("oldStr").unwrap_or_default(), s("newStr")?)]))
    });
    crate::context::finish(asked, said, change)
}
